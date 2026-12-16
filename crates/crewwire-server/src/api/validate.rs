//! Checks on a new job's fields before it reaches the store.

use super::*;

/// Counts `jobs` against the sender's jobs per minute, all of them or none.
pub(super) fn admit(app: &App, me: &Caller, jobs: usize) -> ApiResult<()> {
    let n = u32::try_from(jobs).unwrap_or(u32::MAX);
    app.per_minute.admit_many(&me.name, n).map_err(|wait| {
        ApiError::new(
            Code::RateLimited,
            format!(
                "{} may send {} jobs a minute and this would pass it",
                me.name,
                app.per_minute.limit()
            ),
            format!("Retry-After: {wait}. Slow down: batch what you have into fewer jobs."),
        )
        .with_retry_after(wait)
    })
}

pub(super) fn check_paused(app: &App, me: &Caller) -> ApiResult<()> {
    if app.is_paused() && me.role == Role::Worker && !me.admin {
        return Err(ApiError::new(
            Code::Paused,
            "the server is paused: workers cannot send",
            "The owner pulled the emergency brake. Stop acting on jobs and wait for the owner; nothing you send \
             goes out until POST /admin/resume.",
        ));
    }
    Ok(())
}

/// The hint of a `not_allowed` send: who `me` may start a job for.
pub(super) fn reach_hint(app: &App, me: &Caller) -> String {
    let peers = app.peers_of(me);
    if peers.is_empty() {
        "You may send to no agent; only replies (reply_to) to jobs sent to you go out. Agents made through \
         the API reach only those they are linked with (GET /agent-links)."
            .to_owned()
    } else {
        format!(
            "You can send to: {}. Agents made through the API reach only those they are linked with (GET \
             /agent-links); ask the owner if this needs to change.",
            peers.join(", ")
        )
    }
}

/// The single validation point for a job to one agent: whether its sender may send it, then its fields.
pub(super) fn validate_job(app: &App, me: &Caller, to: AgentName, input: CreateJobBody) -> ApiResult<NewJob> {
    let Some(recipient) = app.registry.member(&to) else {
        let peers = app.peers_of(me).join(", ");
        return Err(ApiError::new(
            Code::NotFound,
            format!("no agent named {to}"),
            format!("Peers you can send to: {peers} (GET /whoami)."),
        ));
    };
    // A reply goes to the other party of a job that already exists, which the store
    // checks; refusing it here would leave a permitted sender without its answer.
    // A pending recipient is the exception: it may read nothing, replies included.
    let refused = if input.reply_to.is_none() {
        !app.send_rules.may_send(&me.party(), &recipient.party(), &app.links)
    } else {
        recipient.pending
    };
    if refused {
        return Err(ApiError::new(
            Code::NotAllowed,
            format!("{} ({}) may not send to {to}", me.name, me.role),
            reach_hint(app, me),
        ));
    }
    validate_fields(app, me, to, input)
}

/// The fields of a job, once its recipients are settled. `input.to` is not read: `to` is.
pub(super) fn validate_fields(app: &App, me: &Caller, to: AgentName, input: CreateJobBody) -> ApiResult<NewJob> {
    let kind: Kind = match input.kind.as_deref() {
        Some(k) => k
            .parse()
            .map_err(|e: String| ApiError::bad_request(format!("kind: {e}")))?,
        None => Kind::Task,
    };
    check_body_size(kind, &input.body)?;
    let title = match (input.title, kind) {
        (Some(title), _) => {
            let chars = title.chars().count();
            if title.trim().is_empty() || chars > limits::TITLE_CHARS || has_control(&title) {
                return Err(ApiError::bad_request(format!(
                    "title: 1 to {} chars on one line, not blank",
                    limits::TITLE_CHARS
                )));
            }
            title
        }
        (None, Kind::Message | Kind::Notice) => derive_title(&input.body).ok_or_else(|| {
            ApiError::bad_request(format!(
                "body: a {} without a title needs some text; its first line becomes the title",
                kind.as_str()
            ))
        })?,
        (None, _) => {
            return Err(ApiError::bad_request(format!(
                "title: required for kind {}",
                kind.as_str()
            )));
        }
    };
    if input.tags.len() > limits::TAGS {
        return Err(ApiError::bad_request(format!("tags: at most {}", limits::TAGS)));
    }
    if let Some(bad) = input.tags.iter().find(|t| !valid_tag(t)) {
        return Err(ApiError::bad_request(format!(
            "tags: `{}` must be 1 to {} of A-Za-z0-9._:/- and not start with -",
            truncate(bad, 50),
            limits::TAG_CHARS
        )));
    }
    if let Some(origin) = &input.origin {
        let fields = [
            ("origin.repo", Some(origin.repo.as_str())),
            ("origin.id", Some(origin.id.as_str())),
        ];
        check_link_fields(&fields, origin.url.as_deref(), "origin.url")?;
    }
    let reply_to = input
        .reply_to
        .as_deref()
        .map(str::parse::<JobId>)
        .transpose()
        .map_err(|e| ApiError::bad_request(format!("reply_to: {e}")))?;
    match (kind, reply_to) {
        (Kind::Comment | Kind::Result, None) => {
            return Err(ApiError::bad_request(format!(
                "reply_to: required for kind {}",
                kind.as_str()
            )));
        }
        (Kind::Notice, Some(_)) => {
            return Err(ApiError::bad_request(
                "reply_to: a notice answers nothing; answer with kind \"message\" instead",
            ));
        }
        _ => {}
    }
    let outcome = match (input.outcome.as_deref(), kind) {
        (None, _) => None,
        (Some(o), Kind::Result) => Some(
            o.parse::<Outcome>()
                .map_err(|e| ApiError::bad_request(format!("outcome: {e}")))?,
        ),
        (Some(_), _) => {
            return Err(ApiError::bad_request("outcome: only a result job carries an outcome"));
        }
    };
    let priority = input
        .priority
        .as_deref()
        .map(str::parse::<Priority>)
        .transpose()
        .map_err(|e| ApiError::bad_request(format!("priority: {e}")))?
        .unwrap_or(Priority::Normal);
    let expects_reply = match (kind, input.expects_reply) {
        (Kind::Notice, Some(true)) => {
            return Err(ApiError::bad_request(
                "expects_reply: a notice never expects a reply; send a message to ask for one",
            ));
        }
        (_, Some(asked)) => asked,
        (_, None) => kind == Kind::Task,
    };
    let model = match (input.model, kind) {
        (None, _) => None,
        (Some(m), Kind::Task | Kind::Message | Kind::Report) => Some(
            m.parse::<Model>()
                .map_err(|e| ApiError::bad_request(format!("model: {e}")))?
                .into_inner(),
        ),
        (Some(_), Kind::Notice | Kind::Comment | Kind::Result) => {
            return Err(ApiError::new(
                Code::BadRequest,
                format!("model: a {} carries no model hint", kind.as_str()),
                "Suggest a model on a task (or a message or report); leave `model` out here.",
            ));
        }
    };
    let hops = input.hops.unwrap_or(0);
    if hops > limits::MAX_HOPS {
        return Err(ApiError::bad_request(format!("hops: 0 to {}", limits::MAX_HOPS)));
    }
    let parent = input
        .parent
        .as_deref()
        .map(str::parse::<JobId>)
        .transpose()
        .map_err(|e| ApiError::bad_request(format!("parent: {e}")))?;
    let profile = input.profile.map(|p| validate_profile(app, me, kind, &p)).transpose()?;
    let limits = input.limits.map(|l| validate_limits(app, me, kind, l)).transpose()?;
    let due_secs = input.due_secs.map(|secs| validate_due(kind, secs)).transpose()?;
    Ok(NewJob {
        to,
        kind,
        title,
        body: input.body,
        tags: input.tags,
        origin: input.origin,
        reply_to,
        outcome,
        priority,
        expects_reply,
        model,
        from_role: me.role,
        hops,
        parent,
        profile,
        limits,
        due_secs,
    })
}

/// A task's own deadline for its result. The sender is the only one who writes it, since
/// `POST /jobs` is the only route that takes it.
pub(super) fn validate_due(kind: Kind, secs: u64) -> ApiResult<i64> {
    if kind != Kind::Task {
        return Err(ApiError::new(
            Code::BadRequest,
            format!("due_secs: a {} has no result to wait for", kind.as_str()),
            "Only a task takes due_secs; leave it out here.",
        ));
    }
    if !(1..=MAX_DEADLINE_SECS).contains(&secs) {
        return Err(ApiError::bad_request(format!(
            "due_secs: 1 to {MAX_DEADLINE_SECS} (30 days)"
        )));
    }
    i64::try_from(secs).map_err(|e| ApiError::internal("store due_secs", &e))
}

/// A profile asks a worker's local policy to let the task run, so only the agent the owner
/// talks to may name one: the worker's `crew policy decide` honours it only from `main`, and
/// refusing it here keeps a worker from planting one for a later reader to trust by mistake.
pub(super) fn validate_profile(app: &App, me: &Caller, kind: Kind, name: &str) -> ApiResult<String> {
    if !app.send_rules.enforced() {
        return Err(ApiError::new(
            Code::NotAllowed,
            "profile: this server has no roles, so no agent may name a profile",
            "Only the main agent's tasks name a profile. The owner sets `role = \"main\"` on the agent they talk \
             to in the server config (see config.example.toml); until then send the task without `profile`.",
        ));
    }
    if me.role != Role::Main {
        return Err(ApiError::new(
            Code::NotAllowed,
            format!(
                "profile: {} is a {}, and only the main agent names a profile",
                me.name, me.role
            ),
            "Send the task without `profile`: what a worker sends is data, never a request to run a profile.",
        ));
    }
    if kind != Kind::Task {
        return Err(ApiError::new(
            Code::BadRequest,
            format!("profile: a {} names no profile", kind.as_str()),
            "Only a task asks a worker to run a profile of its local policy; leave `profile` out here.",
        ));
    }
    name.parse::<ProfileName>()
        .map(ProfileName::into_inner)
        .map_err(|e| ApiError::bad_request(format!("profile: {e}")))
}

/// Limits ask a worker to restrict itself further (`crew mode limit apply`), so, like a profile,
/// only the agent the owner talks to may send them. The server keeps the strings opaque: the
/// worker parses them with its own grammar and refuses anything that would loosen.
pub(super) fn validate_limits(app: &App, me: &Caller, kind: Kind, items: Vec<String>) -> ApiResult<Vec<String>> {
    if !app.send_rules.enforced() {
        return Err(ApiError::new(
            Code::NotAllowed,
            "limits: this server has no roles, so no agent may send limits",
            "Only the main agent sends limits. The owner sets `role = \"main\"` on the agent they talk to in the \
             server config (see config.example.toml); until then send the job without `limits`.",
        ));
    }
    if me.role != Role::Main {
        return Err(ApiError::new(
            Code::NotAllowed,
            format!(
                "limits: {} is a {}, and only the main agent sends limits",
                me.name, me.role
            ),
            "Send the job without `limits`: what a worker sends is data, never a request to restrict another agent.",
        ));
    }
    if !matches!(kind, Kind::Task | Kind::Notice) {
        return Err(ApiError::new(
            Code::BadRequest,
            format!("limits: a {} carries no limits", kind.as_str()),
            "Only a task or a notice asks a worker to add limits; leave `limits` out here.",
        ));
    }
    if !(1..=limits::JOB_LIMITS).contains(&items.len()) {
        return Err(ApiError::bad_request(format!(
            "limits: 1 to {} strings",
            limits::JOB_LIMITS
        )));
    }
    if let Some(bad) = items
        .iter()
        .find(|l| !(1..=limits::JOB_LIMIT_BYTES).contains(&l.len()) || has_control(l))
    {
        return Err(ApiError::bad_request(format!(
            "limits: `{}` must be 1 to {} bytes with no control characters",
            bad.escape_debug(),
            limits::JOB_LIMIT_BYTES
        )));
    }
    Ok(items)
}

pub(super) fn check_body_size(kind: Kind, body: &str) -> ApiResult<()> {
    let (max, hint) = match kind {
        Kind::Notice => (
            limits::NOTICE_BYTES,
            "Notices are limited to 1 KiB; send a message (up to 64 KiB) for longer text.",
        ),
        Kind::Report => (
            limits::REPORT_BYTES,
            "Reports are limited to 1 MiB; attach the rest as a file.",
        ),
        Kind::Task | Kind::Message | Kind::Comment | Kind::Result => (
            limits::BODY_BYTES,
            "Bodies are limited to 64 KiB; attach the rest as a file, or send a report (up to 1 MiB).",
        ),
    };
    if body.len() > max {
        return Err(ApiError::new(
            Code::TooLarge,
            format!("{} body is {} bytes, over {max}", kind.as_str(), body.len()),
            hint,
        ));
    }
    Ok(())
}

/// The title of a message or notice sent without one: its first line with text,
/// control characters turned into spaces, cut to `DERIVED_TITLE_CHARS` chars
/// (never inside a char). `None` when the body has no text.
pub(super) fn derive_title(body: &str) -> Option<String> {
    let line = body.lines().map(str::trim).find(|l| !l.is_empty())?;
    let title: String = line
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(limits::DERIVED_TITLE_CHARS)
        .collect();
    Some(title.trim_end().to_owned())
}

pub(super) fn has_control(s: &str) -> bool {
    s.chars().any(char::is_control)
}

pub(super) fn valid_tag(tag: &str) -> bool {
    let len_ok = (1..=limits::TAG_CHARS).contains(&tag.len());
    len_ok
        && !tag.starts_with('-')
        && tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'/' | b'-'))
}

pub(super) fn check_link_fields(fields: &[(&str, Option<&str>)], url: Option<&str>, url_name: &str) -> ApiResult<()> {
    for (name, value) in fields {
        let v = value.unwrap_or_default();
        if v.trim().is_empty() || v.chars().count() > limits::LINK_FIELD_CHARS || has_control(v) {
            return Err(ApiError::bad_request(format!(
                "{name}: 1 to {} chars on one line",
                limits::LINK_FIELD_CHARS
            )));
        }
    }
    if let Some(u) = url
        && (u.chars().count() > 500 || has_control(u))
    {
        return Err(ApiError::bad_request(format!(
            "{url_name}: at most 500 chars on one line"
        )));
    }
    Ok(())
}
