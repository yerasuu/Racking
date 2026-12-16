//! Inbox and outbox listings, their waits, and job links.

use super::*;

/// `since`, `limit` and (for waits) the deadline, read once from the query.
pub(super) struct ListArgs {
    pub(super) since: Seq,
    pub(super) limit: u32,
    pub(super) deadline: Instant,
}

pub(super) fn list_args(call: &Call<'_>) -> ApiResult<ListArgs> {
    let since = call.query::<Seq>("since")?.unwrap_or_default();
    let limit = match call.query_raw("limit") {
        None => limits::LIST_DEFAULT,
        Some(text) => text
            .parse::<u32>()
            .ok()
            .filter(|n| (1..=limits::LIST_MAX).contains(n))
            .ok_or_else(|| ApiError::bad_request(format!("limit: 1 to {}", limits::LIST_MAX)))?,
    };
    let timeout = match call.query_raw("timeout") {
        None => limits::WAIT_DEFAULT_SECS,
        Some(text) => text
            .parse::<u64>()
            .map_err(|_| ApiError::bad_request("timeout: whole seconds, 0 to 55"))?
            .min(limits::WAIT_MAX_SECS),
    };
    Ok(ListArgs {
        since,
        limit,
        deadline: Instant::now() + Duration::from_secs(timeout),
    })
}

pub(super) fn inbox(app: &App, call: &mut Call<'_>) -> ApiResult<Reply> {
    let args = list_args(call)?;
    let state = call.query::<State>("state")?;
    let delivery = match call.query_raw("peek") {
        None | Some("0") => store::Delivery::Deliver,
        Some("1") => store::Delivery::Peek,
        Some(_) => return Err(ApiError::bad_request("peek: 1 or 0")),
    };
    let listing = app
        .store
        .inbox_with(call.me()?, args.since, state, args.limit, delivery)?;
    ok(app.listing_json(&listing))
}

pub(super) fn inbox_wait(app: &App, call: &mut Call<'_>) -> ApiResult<Reply> {
    let args = list_args(call)?;
    let me = call.me()?;
    let _online = Waiting::new(app, me);
    let listing = app
        .store
        .wait(args.deadline, |s| s.inbox(me, args.since, None, args.limit))?;
    ok(with_update_notice(app, call, app.listing_json(&listing)))
}

pub(super) fn outbox(app: &App, call: &mut Call<'_>) -> ApiResult<Reply> {
    let args = list_args(call)?;
    ok(app.listing_json(&app.store.outbox(call.me()?, args.since, args.limit)?))
}

pub(super) fn outbox_wait(app: &App, call: &mut Call<'_>) -> ApiResult<Reply> {
    let args = list_args(call)?;
    let me = call.me()?;
    let _online = Waiting::new(app, me);
    let listing = app
        .store
        .wait(args.deadline, |s| s.outbox(me, args.since, args.limit))?;
    ok(app.listing_json(&listing))
}

/// Keeps `me` online for as long as a wait blocks; its end counts as activity.
pub(super) struct Waiting<'a> {
    app: &'a App,
    me: &'a AgentName,
}

impl<'a> Waiting<'a> {
    fn new(app: &'a App, me: &'a AgentName) -> Self {
        app.presence.begin_wait(me);
        Self { app, me }
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.app.seen(self.me, self.app.presence.end_wait(self.me));
    }
}

pub(super) fn links(app: &App, call: &mut Call<'_>) -> ApiResult<Reply> {
    let job = call.query::<JobId>("job")?;
    let links = app.store.links(call.me()?, job)?;
    ok(json!({"links": links.iter().map(store::Link::to_json).collect::<Vec<_>>()}))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LinkBody {
    repo: String,
    id: String,
    #[serde(default)]
    url: Option<String>,
}

pub(super) fn put_link(app: &App, call: &mut Call<'_>) -> ApiResult<Reply> {
    let id: JobId = call.param(0)?;
    let input: LinkBody = call.body()?;
    check_link_fields(
        &[("repo", Some(&input.repo)), ("id", Some(&input.id))],
        input.url.as_deref(),
        "url",
    )?;
    let link = app
        .store
        .put_link(call.me()?, id, &input.repo, &input.id, input.url.as_deref())?;
    ok(link.to_json())
}
