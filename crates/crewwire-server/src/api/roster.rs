//! `GET /whoami`, the agent roster and each agent's self-description.

use super::*;

pub(super) fn whoami(app: &App, call: &mut Call<'_>) -> ApiResult<Reply> {
    let me = call.caller()?;
    let rules = app.store.upload_rules();
    let body = json!({
        "agent": me.name.as_str(),
        "role": me.role.as_str(),
        "roles_enforced": app.send_rules.enforced(),
        "admin": me.admin,
        "paused": app.is_paused(),
        "peers": app.peers_of(me),
        "limits": {
            "title_chars": limits::TITLE_CHARS,
            "body_bytes": limits::BODY_BYTES,
            "notice_bytes": limits::NOTICE_BYTES,
            "report_bytes": limits::REPORT_BYTES,
            "inline_bytes": limits::INLINE_BYTES,
            "tags": limits::TAGS,
            "tag_chars": limits::TAG_CHARS,
            "files_per_job": limits::FILES_PER_JOB,
            "file_bytes": limits::FILE_BYTES,
            "upload_file_bytes": rules.max_file_bytes,
            "upload_chunk_bytes": rules.chunk_bytes,
            "job_file_bytes": rules.max_job_bytes,
            "wait_default_secs": limits::WAIT_DEFAULT_SECS,
            "wait_max_secs": limits::WAIT_MAX_SECS,
            "list_max": limits::LIST_MAX,
            "idempotency_key_chars": limits::IDEMPOTENCY_KEY_CHARS,
            "max_hops": limits::MAX_HOPS,
            "recipients": limits::RECIPIENTS,
            "open_tasks_per_pair": app.store.open_task_limit(),
            "open_jobs_per_sender": app.store.open_job_limit(),
            "jobs_per_minute": app.per_minute.limit(),
        },
        "quota": {"used": app.store.quota_used(&me.name)?, "limit": rules.per_agent_bytes},
        "version": env!("CARGO_PKG_VERSION"),
        "server_id": app.store.server_id(),
        "features": FEATURES,
    });
    ok(with_update_notice(app, call, body))
}

/// What `GET /whoami` says this server does beyond the base protocol, for clients to check
/// before they rely on it.
pub(super) const FEATURES: &[&str] = &["receipts", "deliveries", "signatures", "update_notice"];

pub(super) fn agents(app: &App, call: &mut Call<'_>) -> ApiResult<Reply> {
    call.me()?;
    let mut all = app.presence.to_json();
    if let Some(list) = all["agents"].as_array_mut() {
        for entry in list {
            let role = entry["name"]
                .as_str()
                .and_then(|n| n.parse().ok())
                .and_then(|n| app.registry.role_of(&n));
            entry["role"] = json!(role.map(Role::as_str));
        }
    }
    ok(all)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AgentInfoBody {
    #[serde(default)]
    about: Option<String>,
    #[serde(default)]
    rack_version: Option<String>,
    #[serde(default)]
    os: Option<String>,
    #[serde(default)]
    capabilities: Option<Vec<String>>,
    /// The delivery daemon's summary of its child; left out or null keeps the one shown.
    #[serde(default)]
    child: Option<ChildBody>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ChildBody {
    state: String,
    #[serde(default)]
    paused_until: Option<String>,
    #[serde(default)]
    launches_hour: Option<u32>,
    #[serde(default)]
    last_turn_at: Option<String>,
    #[serde(default)]
    last_stop_reason: Option<String>,
}

/// Highest `launches_hour`: one launch a second, far above any real schedule.
const LAUNCHES_HOUR_MAX: u32 = 3600;
/// Longest `last_stop_reason`.
const STOP_REASON_CHARS: usize = 32;

pub(super) fn put_agent_info(app: &App, call: &mut Call<'_>) -> ApiResult<Reply> {
    let me = call.me()?;
    let mut input: AgentInfoBody = call.body()?;
    let child = input.child.take().map(validate_child).transpose()?;
    let change = validate_info(input)?;
    if let Some(child) = child
        && let Some(due) = app.presence.set_child(me, child)
        && let Err(e) = app.store.save_child(me, &due)
    {
        // A lost write costs at most a minute of the summary after a restart: logged, not answered.
        tracing::warn!(target: "crewwire::presence", agent = %me, error = %e.message, "could not save the child summary");
    }
    // A daemon that posts only its child summary costs no write beyond the one-a-minute flush.
    if change.is_empty() {
        return ok(app.presence.agent_json(me));
    }
    ok(app
        .presence
        .update_info(me, change, |info| app.store.save_agent_info(me, info))?)
}

/// The single validation point of `child`: a closed set of states, times in the protocol's one
/// format, a bounded count and a snake_case code. Free text is refused, not cut: every agent reads it.
pub(super) fn validate_child(input: ChildBody) -> ApiResult<Child> {
    let state = input
        .state
        .parse::<ChildState>()
        .map_err(|e| ApiError::bad_request(format!("child.state: {e}")))?;
    let time = |name: &str, value: Option<String>| -> ApiResult<Option<i64>> {
        value
            .map(|text| {
                text.parse::<UtcTime>()
                    .map(UtcTime::get)
                    .map_err(|e| ApiError::bad_request(format!("child.{name}: {e}")))
            })
            .transpose()
    };
    if let Some(n) = input.launches_hour
        && n > LAUNCHES_HOUR_MAX
    {
        return Err(ApiError::bad_request(format!(
            "child.launches_hour: 0 to {LAUNCHES_HOUR_MAX}"
        )));
    }
    let reason = input.last_stop_reason;
    if let Some(code) = &reason
        && !is_stop_code(code)
    {
        return Err(ApiError::new(
            Code::BadRequest,
            format!(
                "child.last_stop_reason: `{}` must be 1 to {STOP_REASON_CHARS} of a-z0-9_ starting with a letter",
                truncate(code, 40).escape_debug()
            ),
            "Send a short code such as `turn_limit` or `crashed`, never a message: every agent reads it.",
        ));
    }
    Ok(Child {
        state,
        paused_until: time("paused_until", input.paused_until)?,
        launches_hour: input.launches_hour,
        last_turn_at: time("last_turn_at", input.last_turn_at)?,
        last_stop_reason: reason,
    })
}

fn is_stop_code(code: &str) -> bool {
    (1..=STOP_REASON_CHARS).contains(&code.len())
        && code.starts_with(|c: char| c.is_ascii_lowercase())
        && code
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// The single validation point of `PUT /agents/me`: an empty string clears a field.
pub(super) fn validate_info(input: AgentInfoBody) -> ApiResult<InfoUpdate> {
    let about = input
        .about
        .map(|text| text.parse::<About>().map(About::into_inner))
        .transpose()
        .map_err(|e| ApiError::bad_request(format!("about: {e}")))?
        .map(|text| (!text.is_empty()).then_some(text));
    let label = |name: &str, value: Option<String>| -> ApiResult<Option<Option<String>>> {
        value
            .map(|text| {
                if text.trim().is_empty() {
                    return Ok(None);
                }
                text.parse::<Label>()
                    .map(|l| Some(l.into_inner()))
                    .map_err(|e| ApiError::bad_request(format!("{name}: {e}")))
            })
            .transpose()
    };
    let capabilities = input.capabilities.map(capability_list).transpose()?;
    Ok(InfoUpdate {
        about,
        rack_version: label("rack_version", input.rack_version)?,
        os: label("os", input.os)?,
        capabilities,
    })
}

/// Checks and lowercases each capability; a repeated one is kept once, in first-seen order.
pub(super) fn capability_list(items: Vec<String>) -> ApiResult<Vec<String>> {
    if items.len() > Capability::MAX_ITEMS {
        return Err(ApiError::bad_request(format!(
            "capabilities: at most {} items",
            Capability::MAX_ITEMS
        )));
    }
    let mut list = Vec::with_capacity(items.len());
    for item in items {
        let cap = item
            .parse::<Capability>()
            .map_err(|e| ApiError::bad_request(format!("capabilities: {e}")))?
            .into_inner();
        if !list.contains(&cap) {
            list.push(cap);
        }
    }
    Ok(list)
}
