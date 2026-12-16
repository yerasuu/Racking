//! Presence rows persisted across restarts.

use super::*;

/// The daemon's child summary, as JSON; databases made before it lack the column.
pub(super) const CHILD_COLUMNS: &[(&str, &str, &str)] = &[("agents", "child", "TEXT")];

impl Store {
    /// Presence rows kept from earlier runs, for `Presence::new`.
    pub fn load_agents(&self) -> Result<Vec<presence::Stored>, String> {
        let conn = self.db();
        let mut stmt = conn
            .prepare("SELECT name, last_seen, about, rack_version, os, capabilities, daemon_seen_at, child FROM agents")
            .map_err(|e| format!("cannot read the agents table: {e}"))?;
        let rows = stmt
            .query_map([], |row| {
                Ok(presence::Stored {
                    name: row.get(0)?,
                    last_seen: row.get(1)?,
                    daemon_seen: row.get(6)?,
                    info: presence::Info {
                        about: row.get(2)?,
                        rack_version: row.get(3)?,
                        os: row.get(4)?,
                        capabilities: row
                            .get::<_, Option<JsonCol<Vec<String>>>>(5)?
                            .map(|c| c.0)
                            .unwrap_or_default(),
                    },
                    // Written only from a validated `Child`; anything else is dropped rather than shown.
                    child: row
                        .get::<_, Option<String>>(7)?
                        .and_then(|text| serde_json::from_str(&text).ok()),
                })
            })
            .map_err(|e| format!("cannot read the agents table: {e}"))?;
        rows.collect::<Result<_, _>>()
            .map_err(|e| format!("cannot read the agents table: {e}"))
    }

    /// Writes what `Presence::touch` found due: `last_seen` (never moved back) and the client software.
    pub fn save_seen(&self, agent: &AgentName, seen: &presence::Flush) -> ApiResult<()> {
        self.db().execute(
            "INSERT INTO agents (name, last_seen, rack_version, os) VALUES (?1, ?2, ?3, ?4) \
             ON CONFLICT (name) DO UPDATE SET last_seen = max(coalesce(last_seen, ?2), ?2), \
             rack_version = ?3, os = ?4",
            params![agent.as_str(), seen.at, seen.rack_version, seen.os],
        )?;
        Ok(())
    }

    /// When the agent's delivery daemon was last seen (`Presence::touch_daemon`). Once set, the
    /// overdue sweep times `deliver` and `handoff` for the jobs sent to it.
    #[cfg(test)]
    pub fn save_daemon_seen(&self, agent: &AgentName, at: i64) -> ApiResult<()> {
        self.db().execute(
            "INSERT INTO agents (name, daemon_seen_at) VALUES (?1, ?2) \
             ON CONFLICT (name) DO UPDATE SET daemon_seen_at = max(coalesce(daemon_seen_at, ?2), ?2)",
            params![agent.as_str(), at],
        )?;
        Ok(())
    }

    /// What `Presence::touch_daemon` found due, in one write: `daemon_seen_at` (never moved back)
    /// and the child summary as memory has it.
    pub fn save_daemon_flush(&self, agent: &AgentName, flush: &presence::DaemonFlush) -> ApiResult<()> {
        let child = flush
            .child
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| ApiError::internal("encode the child summary", &e))?;
        self.db().execute(
            "INSERT INTO agents (name, daemon_seen_at, child) VALUES (?1, ?2, ?3) \
             ON CONFLICT (name) DO UPDATE SET daemon_seen_at = max(coalesce(daemon_seen_at, ?2), ?2), child = ?3",
            params![agent.as_str(), flush.at, child],
        )?;
        Ok(())
    }

    /// A child summary `Presence::set_child` found due.
    pub fn save_child(&self, agent: &AgentName, child: &presence::Child) -> ApiResult<()> {
        let text = serde_json::to_string(child).map_err(|e| ApiError::internal("encode the child summary", &e))?;
        self.db().execute(
            "INSERT INTO agents (name, child) VALUES (?1, ?2) ON CONFLICT (name) DO UPDATE SET child = ?2",
            params![agent.as_str(), text],
        )?;
        Ok(())
    }

    pub fn save_agent_info(&self, agent: &AgentName, info: &presence::Info) -> ApiResult<()> {
        let capabilities = (!info.capabilities.is_empty())
            .then(|| serde_json::to_string(&info.capabilities))
            .transpose()
            .map_err(|e| ApiError::internal("encode capabilities", &e))?;
        self.db().execute(
            "INSERT INTO agents (name, about, rack_version, os, capabilities) VALUES (?1, ?2, ?3, ?4, ?5) \
             ON CONFLICT (name) DO UPDATE SET about = ?2, rack_version = ?3, os = ?4, capabilities = ?5",
            params![agent.as_str(), info.about, info.rack_version, info.os, capabilities],
        )?;
        Ok(())
    }
}
