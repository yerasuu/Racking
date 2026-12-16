//! The receipt routes: `GET /overdue`, `POST /jobs/{id}/close`, and the delivery daemon's
//! `GET /deliveries/wait`, `POST /jobs/{id}/delivered` and `POST /jobs/{id}/handoff`. Times are
//! always the server's: no route takes a timestamp.

use serde::Deserialize;
use serde_json::json;
use tiny_http::Request;

use super::{App, Call, Reply, admin, header_in, list_args, ok, with_update_notice};
use crate::error::{ApiError, ApiResult, Code};
use crate::policy::Role;
use crate::registry::Caller;
use crate::store::{Closer, Handoff, OverdueEntry, Via, View, limits};
use crate::types::{AgentName, JobId};

/// The header that labels the delivery daemon's requests. A label, not a credential: any holder
/// of the agent's token can send it.
const CLIENT_HEADER: &str = "X-Crew-Client";
/// Longest `handoff_error` stored.
const HANDOFF_ERROR_CHARS: usize = 200;
/// Highest `attempt` accepted; far above any retry schedule, and it keeps the count small.
const MAX_ATTEMPT: i64 = 1_000_000;

pub(super) fn is_daemon(request: &Request) -> bool {
    header_in(request, CLIENT_HEADER).is_some_and(|v| v.trim() == "daemon")
}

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
        tracing::info!(target: "crewwire::delivery", agent = %me.name, job = %id, kind = job.kind.as_str(), "closed an overdue job");
    }
    ok(job.to_json(crate::store::View::Summary))
}

pub(super) fn deliveries_wait(app: &App, call: &mut Call<'_>) -> ApiResult<Reply> {
    if !is_daemon(call.request) {
        return Err(ApiError::new(
            Code::BadRequest,
            "GET /deliveries/wait is for the delivery daemon",
            "An agent reads its jobs with GET /inbox or /inbox/wait. The daemon (`crew daemon`) sends \
             `X-Crew-Client: daemon`.",
        ));
    }
    let args = list_args(call)?;
    let me = call.me()?;
    let _online = DaemonWaiting::new(app, me);
    let listing = app
        .store
        .wait(args.deadline, |s| s.deliveries(me, args.since, args.limit))?;
    let mut body = json!({
        "jobs": listing.jobs.iter().map(|j| j.to_json(View::Full)).collect::<Vec<_>>(),
        "next": listing.next,
        "server_id": app.store.server_id(),
    });
    body["paused"] = app.is_paused().into();
    ok(with_update_notice(app, call, body))
}

/// Keeps the agent's daemon shown as present while its long poll blocks.
struct DaemonWaiting<'a> {
    app: &'a App,
    me: &'a AgentName,
}

impl<'a> DaemonWaiting<'a> {
    fn new(app: &'a App, me: &'a AgentName) -> Self {
        app.presence.begin_daemon_wait(me);
        Self { app, me }
    }
}

impl Drop for DaemonWaiting<'_> {
    fn drop(&mut self) {
        self.app.presence.end_daemon_wait(self.me);
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeliveredBody {
    server_id: String,
}

pub(super) fn delivered(app: &App, call: &mut Call<'_>) -> ApiResult<Reply> {
    let id: JobId = call.param(0)?;
    let input: DeliveredBody = call.body()?;
    let job = app.store.confirm_delivered(call.me()?, id, &input.server_id)?;
    ok(job.to_json(View::Summary))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HandoffBody {
    via: String,
    attempt: i64,
    outcome: String,
    #[serde(default)]
    error: Option<String>,
}

pub(super) fn handoff(app: &App, call: &mut Call<'_>) -> ApiResult<Reply> {
    let id: JobId = call.param(0)?;
    let report = validate_handoff(call.body()?)?;
    let job = app.store.record_handoff(call.me()?, id, &report)?;
    ok(job.to_json(View::Summary))
}

/// The single validation point of a handoff report. The error text comes from the recipient's
/// machine and is shown to the sender, so it is cut and kept to one line rather than refused:
/// a report must not be lost over the wording of its error.
fn validate_handoff(input: HandoffBody) -> ApiResult<Handoff> {
    let via: Via = input.via.parse().map_err(ApiError::bad_request)?;
    if !(1..=MAX_ATTEMPT).contains(&input.attempt) {
        return Err(ApiError::bad_request(format!("attempt: 1 to {MAX_ATTEMPT}")));
    }
    let ok = match input.outcome.as_str() {
        "ok" => true,
        "failed" => false,
        _ => return Err(ApiError::bad_request("outcome: ok or failed")),
    };
    let error = input
        .error
        .map(|e| {
            e.chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .take(HANDOFF_ERROR_CHARS)
                .collect::<String>()
                .trim()
                .to_owned()
        })
        .filter(|e| !e.is_empty());
    Ok(Handoff {
        via,
        attempt: input.attempt,
        ok,
        error,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(error: Option<&str>) -> HandoffBody {
        HandoffBody {
            via: "held".to_owned(),
            attempt: 1,
            outcome: "ok".to_owned(),
            error: error.map(str::to_owned),
        }
    }

    #[test]
    fn handoff_errors_are_cut_and_kept_to_one_line() {
        let long = format!("line one\nline\ttwo\u{1b}[31m{}", "é".repeat(300));
        let error = validate_handoff(body(Some(&long)))
            .expect("valid")
            .error
            .expect("error");
        assert_eq!(error.chars().count(), HANDOFF_ERROR_CHARS);
        assert!(error.starts_with("line one line two [31m"), "{error}");
        assert!(!error.chars().any(char::is_control));
        assert_eq!(validate_handoff(body(Some(" \n "))).expect("valid").error, None);
        for (via, attempt, outcome) in [
            ("tty", 1, "ok"),
            ("held", 0, "ok"),
            ("held", MAX_ATTEMPT + 1, "ok"),
            ("held", 1, "maybe"),
        ] {
            let bad = HandoffBody {
                via: via.to_owned(),
                attempt,
                outcome: outcome.to_owned(),
                error: None,
            };
            assert!(validate_handoff(bad).is_err(), "{via} {attempt} {outcome}");
        }
    }
}
