//! The receipt routes: `GET /overdue` and `POST /jobs/{id}/close`. Receipts themselves are
//! written by the store as jobs move; no route takes them as input.

use serde_json::json;

use super::{App, Call, Reply, admin, ok};
use crate::error::{ApiError, ApiResult, Code};
use crate::policy::Role;
use crate::registry::Caller;
use crate::store::{Closer, OverdueEntry, limits};
use crate::types::JobId;

pub(super) const OVERDUE_QUERY: &[(&str, &str)] = &[
    (
        "all",
        "`1` lists every agent's overdue jobs (admin or main agents only, else 403 `not_allowed`); default `0`, \
         the jobs you sent",
    ),
    ("limit", "page size, 1 to 200 (default 50)"),
];

/// Agents the owner trusts with every job: the admin agents and the main agent.
fn oversees(me: &Caller) -> bool {
    me.admin || me.role == Role::Main
}

pub(super) fn overdue(app: &App, call: &mut Call<'_>) -> ApiResult<Reply> {
    let me = call.caller()?;
    let everyone = match call.query_raw("all") {
        None | Some("0") => false,
        Some("1") => true,
        Some(_) => return Err(ApiError::bad_request("all: 1 or 0")),
    };
    if everyone && !oversees(me) {
        return Err(ApiError::new(
            Code::NotAllowed,
            format!("{} ({}) may list only its own overdue jobs", me.name, me.role),
            "Leave out all=1: GET /overdue lists the jobs you sent. Every agent's are for admin and main agents.",
        ));
    }
    let limit = match call.query_raw("limit") {
        None => limits::LIST_DEFAULT,
        Some(text) => text
            .parse::<u32>()
            .ok()
            .filter(|n| (1..=limits::LIST_MAX).contains(n))
            .ok_or_else(|| ApiError::bad_request(format!("limit: 1 to {}", limits::LIST_MAX)))?,
    };
    let jobs = app.store.overdue(&me.name, everyone, limit)?;
    ok(json!({
        "jobs": jobs.iter().map(OverdueEntry::to_json).collect::<Vec<_>>(),
        "paused": app.is_paused(),
    }))
}

pub(super) fn close(app: &App, call: &mut Call<'_>) -> ApiResult<Reply> {
    let id: JobId = call.param(0)?;
    let me = call.caller()?;
    let closer = if oversees(me) { Closer::Override } else { Closer::Sender };
    let (job, closed) = app.store.close_job(&me.name, id, closer)?;
    if closed {
        let target = id.to_string();
        admin::record(app, me.name.as_str(), "close_job", Some(&target), "ok");
        tracing::info!(target: "racking::delivery", agent = %me.name, job = %id, kind = job.kind.as_str(), "closed an overdue job");
    }
    ok(job.to_json(crate::store::View::Summary))
}
