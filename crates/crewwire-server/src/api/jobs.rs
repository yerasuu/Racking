//! Creating, reading and moving jobs, and their attachments.

use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CreateJobBody {
    /// An agent name, a list of names or `"*"`; `broadcast::target` reads it.
    pub(super) to: Value,
    #[serde(default)]
    pub(super) kind: Option<String>,
    #[serde(default)]
    pub(super) title: Option<String>,
    #[serde(default)]
    pub(super) body: String,
    #[serde(default)]
    pub(super) tags: Vec<String>,
    #[serde(default)]
    pub(super) origin: Option<Origin>,
    #[serde(default)]
    pub(super) reply_to: Option<String>,
    #[serde(default)]
    pub(super) outcome: Option<String>,
    #[serde(default)]
    pub(super) priority: Option<String>,
    #[serde(default)]
    pub(super) expects_reply: Option<bool>,
    #[serde(default)]
    pub(super) model: Option<String>,
    #[serde(default)]
    pub(super) hops: Option<u8>,
    #[serde(default)]
    pub(super) parent: Option<String>,
    #[serde(default)]
    pub(super) profile: Option<String>,
    #[serde(default)]
    pub(super) limits: Option<Vec<String>>,
    #[serde(default)]
    pub(super) due_secs: Option<u64>,
}

pub(super) fn create_job(app: &App, call: &mut Call<'_>) -> ApiResult<Reply> {
    let me = call.caller()?;
    let input: CreateJobBody = call.body()?;
    let to = match broadcast::target(me, &input.to)? {
        broadcast::Target::One(to) => to,
        broadcast::Target::Many(recipients) => return broadcast::send(app, me, input, recipients),
    };
    let new = validate_job(app, me, to, input)?;
    admit(app, me, 1)?;
    check_paused(app, me)?;
    let job = app.store.create_job(&me.name, new)?;
    Ok(Reply::Json {
        status: 201,
        body: job.to_json(View::Full),
    })
}

pub(super) fn get_job(app: &App, call: &mut Call<'_>) -> ApiResult<Reply> {
    let id: JobId = call.param(0)?;
    let delivery = match call.query_raw("peek") {
        None | Some("0") => store::Delivery::Deliver,
        Some("1") => store::Delivery::Peek,
        Some(_) => return Err(ApiError::bad_request("peek: 1 or 0")),
    };
    ok(app.store.get_job_with(call.me()?, id, delivery)?.to_json(View::Full))
}

pub(super) fn receive_job(app: &App, call: &mut Call<'_>) -> ApiResult<Reply> {
    let id: JobId = call.param(0)?;
    ok(app
        .store
        .move_job(call.me()?, id, Move::Receive, None)?
        .to_json(View::Summary))
}

pub(super) fn accept_job(app: &App, call: &mut Call<'_>) -> ApiResult<Reply> {
    let id: JobId = call.param(0)?;
    ok(app
        .store
        .move_job(call.me()?, id, Move::Accept, None)?
        .to_json(View::Summary))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RejectBody {
    reason: String,
}

pub(super) fn reject_job(app: &App, call: &mut Call<'_>) -> ApiResult<Reply> {
    let id: JobId = call.param(0)?;
    let input: RejectBody = call.body()?;
    let chars = input.reason.chars().count();
    if input.reason.trim().is_empty() || chars > limits::REASON_CHARS {
        return Err(ApiError::bad_request(format!(
            "reason: 1 to {} chars",
            limits::REASON_CHARS
        )));
    }
    ok(app
        .store
        .move_job(call.me()?, id, Move::Reject, Some(&input.reason))?
        .to_json(View::Summary))
}

pub(super) fn cancel_job(app: &App, call: &mut Call<'_>) -> ApiResult<Reply> {
    let id: JobId = call.param(0)?;
    app.store.cancel_job(call.me()?, id)?;
    ok(json!({"id": id.to_string(), "cancelled": true}))
}

pub(super) fn put_attachment(app: &App, call: &mut Call<'_>) -> ApiResult<Reply> {
    let id: JobId = call.param(0)?;
    let name: AttachmentName = call.param(1)?;
    let claimed: Sha256Hex = call
        .header("X-Sha256")
        .ok_or_else(|| ApiError::bad_request("X-Sha256 header is required"))?
        .parse()
        .map_err(ApiError::bad_request)?;
    if call
        .request
        .body_length()
        .is_some_and(|n| n as u64 > limits::FILE_BYTES)
    {
        return Err(ApiError::new(
            Code::TooLarge,
            "file is over the per-file limit",
            format!(
                "At most {} MiB per file: split it or send a git bundle.",
                limits::FILE_BYTES >> 20
            ),
        ));
    }
    app.store
        .check_disk(call.request.body_length().map_or(0, |n| n as u64))?;
    let content_type = call.header("Content-Type").map(|c| truncate(c, 100).to_owned());
    let me = call.me()?.clone();
    let att = app.store.put_attachment(
        &me,
        id,
        &name,
        call.request.as_reader(),
        &claimed,
        content_type.as_deref(),
    )?;
    ok(att.to_json())
}

pub(super) fn get_attachment(app: &App, call: &mut Call<'_>) -> ApiResult<Reply> {
    let id: JobId = call.param(0)?;
    let name: AttachmentName = call.param(1)?;
    Ok(Reply::File(app.store.get_attachment(call.me()?, id, &name)?))
}
