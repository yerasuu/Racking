//! Receipts and overdue jobs (`GET /overdue`, `POST /jobs/{id}/close`), shared by `crew` and
//! `crewwire-mcp`. A server before receipts has neither route, so both check `features` first and
//! say so plainly instead of showing a bare 404.

use serde::Deserialize;
use serde_json::Value;

use crate::client::{Client, CrewError, Job, Result};
use crate::text;

/// The `features` entry of `GET /whoami` that receipts, `/overdue` and close need.
pub const FEATURE: &str = "receipts";

/// One entry of `GET /overdue`: a summary written by the server, with the sender's title.
#[derive(Deserialize)]
pub struct OverdueJob {
    pub id: String,
    pub kind: String,
    pub from: String,
    pub to: String,
    pub title: String,
    pub state: String,
    #[serde(default)]
    pub stage: Option<String>,
    #[serde(default)]
    pub age_secs: u64,
}

#[derive(Deserialize)]
pub struct Overdue {
    pub jobs: Vec<OverdueJob>,
    #[serde(default)]
    pub paused: bool,
}

/// Fails with a plain message when the server predates receipts; `what` names the command.
pub fn require(c: &Client, what: &str) -> Result<()> {
    let me: Value = c.get("/whoami")?;
    let has = me["features"]
        .as_array()
        .is_some_and(|f| f.iter().any(|x| x.as_str() == Some(FEATURE)));
    if has {
        return Ok(());
    }
    Err(CrewError::Local(format!(
        "the server at {} has no receipts (GET /whoami lists no `{FEATURE}` feature), so {what} cannot work; \
         the owner must update crewwire-server",
        c.base()
    )))
}

pub fn overdue_path(all: bool) -> &'static str {
    if all {
        "/overdue?all=1&limit=200"
    } else {
        "/overdue?limit=200"
    }
}

/// `j7 overdue read: task boss -> w1, sent, 2 h: Run the probe`.
pub fn line(j: &OverdueJob) -> String {
    format!(
        "{} overdue {}: {} {} -> {}, {}, {}: {}",
        j.id,
        j.stage.as_deref().unwrap_or("?"),
        j.kind,
        j.from,
        j.to,
        j.state,
        text::ago(j.age_secs),
        j.title
    )
}

/// ` [overdue read]` or ` [closed]` after a job of the outbox; nothing when on time.
pub fn tag(j: &Job) -> String {
    match j.delivery.as_ref() {
        Some(d) if d.dead_at.is_some() => " [closed]".to_owned(),
        Some(d) if d.overdue_at.is_some() => format!(" [overdue {}]", d.overdue_stage.as_deref().unwrap_or("?")),
        _ => String::new(),
    }
}

/// `delivery: read 2030-03-17T17:46:40Z, overdue result since ...`, or `None` when nothing is set.
pub fn delivery_line(j: &Job) -> Option<String> {
    let d = j.delivery.as_ref()?;
    let mut parts = Vec::with_capacity(5);
    if let Some(t) = &d.delivered_at {
        parts.push(format!("delivered {t}"));
    }
    if let Some(t) = &d.handoff_at {
        let via = d
            .handoff_via
            .as_deref()
            .map(|v| format!(" via {v}"))
            .unwrap_or_default();
        parts.push(format!("handed off {t}{via}"));
    }
    if let Some(t) = &d.read_at {
        parts.push(format!("read {t}"));
    }
    if let Some(t) = &d.overdue_at {
        parts.push(format!(
            "overdue {} since {t}",
            d.overdue_stage.as_deref().unwrap_or("?")
        ));
    }
    if let Some(t) = &d.dead_at {
        parts.push(format!("closed {t}"));
    }
    (!parts.is_empty()).then(|| format!("delivery: {}", parts.join(", ")))
}

/// What closing did: `j7 closed: failed (abandoned): Run the probe`.
pub fn closed_line(j: &Job) -> String {
    let reason = j.reason.as_deref().map(|r| format!(" ({r})")).unwrap_or_default();
    format!("{} closed: {}{reason}: {}", j.id, j.state, j.title)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(delivery: &str) -> Job {
        serde_json::from_str(&format!(
            r#"{{"id":"j1","from":"a","to":"b","kind":"task","title":"t","state":"sent","seq":1{delivery}}}"#
        ))
        .expect("job")
    }

    #[test]
    fn delivery_shows_only_what_is_set() {
        assert_eq!(delivery_line(&job("")), None, "a server before receipts");
        let empty = job(r#","delivery":{"read_at":null,"overdue_at":null,"dead_at":null,"handoff_attempts":null}"#);
        assert_eq!(delivery_line(&empty), None);
        assert_eq!(tag(&empty), "");
        let late = job(r#","delivery":{"read_at":"R","overdue_at":"O","overdue_stage":"result","future":1}"#);
        assert_eq!(
            delivery_line(&late).as_deref(),
            Some("delivery: read R, overdue result since O")
        );
        assert_eq!(tag(&late), " [overdue result]");
        let dead = job(r#","delivery":{"overdue_at":"O","overdue_stage":"read","dead_at":"D"}"#);
        assert_eq!(tag(&dead), " [closed]");
    }
}
